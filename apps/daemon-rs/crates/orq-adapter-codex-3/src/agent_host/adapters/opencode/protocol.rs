//! Port of apps/daemon/src/agent-host/adapters/opencode/protocol.ts
//!
//! Agent host: OpenCode wire shapes (spec §4.5 OpenCode).
//!
//! Hand-written from the server's own `GET /doc` (`apps/daemon/test/fixtures/opencode/openapi.json`) and from the real frames in
//! `apps/daemon/test/fixtures/opencode/*.ndjson`, captured from **opencode 1.18.5**.
//!
//! These are decode-tolerant *views*, not a generated mirror: a field the adapter does not read is left off (or kept in `extra`
//! where a caller looks further), and a field of the wrong shape reads as absent, so reading one never fails on it. The guards
//! ([`as_raw_event`], [`as_handled_event`]) are what let an unknown frame reach the §10 fallback (surface + `runtime.warning`). A
//! row that carries a frame, or a part, carries the raw `Value` it came as.
use rt::serde_ext::{lenient, lenient_vec};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::sync::LazyLock;

/// The frames the adapter genuinely maps (§4.2/§10): the members of [`OpenCodeHandledEvent`].
const HANDLED_EVENT_TYPES: [&str; 19] = [
    "session.created",
    "session.updated",
    "session.deleted",
    "session.compacted",
    "session.status",
    "session.idle",
    "session.error",
    "message.updated",
    "message.removed",
    "message.part.updated",
    "message.part.delta",
    "message.part.removed",
    "permission.asked",
    "permission.replied",
    "question.asked",
    "question.replied",
    "question.rejected",
    "todo.updated",
    "command.executed",
];

/// Documented (or, for `server.heartbeat`, observed) frames the adapter deliberately ignores. Everything here is *known*: it must
/// not produce a `runtime.warning`, or the timeline fills with noise every ten seconds (fixtures README observation 18).
pub static KNOWN_IGNORED_EVENT_TYPES: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        // Observed live, no session bearing / nothing to render.
        "server.connected",
        "server.heartbeat",
        "session.diff",
        "plugin.added",
        "catalog.updated",
        "reference.updated",
        "integration.updated",
        "integration.connection.updated",
        "models-dev.refreshed",
        // Documented, dormant in 1.18.5: a forward-compat surface.
        "session.next.agent.switched",
        "session.next.model.switched",
        "session.next.moved",
        "session.next.prompted",
        "session.next.prompt.admitted",
        "session.next.context.updated",
        "session.next.synthetic",
        "session.next.shell.started",
        "session.next.shell.ended",
        "session.next.step.started",
        "session.next.step.ended",
        "session.next.step.failed",
        "session.next.text.started",
        "session.next.text.delta",
        "session.next.text.ended",
        "session.next.reasoning.started",
        "session.next.reasoning.delta",
        "session.next.reasoning.ended",
        "session.next.tool.input.started",
        "session.next.tool.input.delta",
        "session.next.tool.input.ended",
        "session.next.tool.called",
        "session.next.tool.progress",
        "session.next.tool.success",
        "session.next.tool.failed",
        "session.next.retried",
        "session.next.compaction.started",
        "session.next.compaction.delta",
        "session.next.compaction.ended",
        "session.next.revert.staged",
        "session.next.revert.cleared",
        "session.next.revert.committed",
        "permission.v2.asked",
        "permission.v2.replied",
        "question.v2.asked",
        "question.v2.replied",
        "question.v2.rejected",
        // Documented, not this client's concern.
        "installation.updated",
        "installation.update-available",
        "file.edited",
        "file.watcher.updated",
        "project.directories.updated",
        "project.updated",
        "pty.created",
        "pty.updated",
        "pty.exited",
        "pty.deleted",
        "lsp.updated",
        "mcp.tools.changed",
        "mcp.browser.open.failed",
        "tui.prompt.append",
        "tui.command.execute",
        "tui.toast.show",
        "tui.session.select",
        "vcs.branch.updated",
        "workspace.ready",
        "workspace.failed",
        "workspace.status",
        "worktree.ready",
        "worktree.failed",
        "global.disposed",
        "server.instance.disposed",
    ])
});

/// `tokens.cache`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeTokenCache {
    #[serde(default, deserialize_with = "count")]
    pub read: i64,
    #[serde(default, deserialize_with = "count")]
    pub write: i64,
}

/// A model call's token counts. One the server left out reads as 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeTokens {
    #[serde(default, deserialize_with = "count")]
    pub input: i64,
    #[serde(default, deserialize_with = "count")]
    pub output: i64,
    #[serde(default, deserialize_with = "count")]
    pub reasoning: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub cache: OpenCodeTokenCache,
    #[serde(default, deserialize_with = "count_opt", skip_serializing_if = "Option::is_none")]
    pub total: Option<i64>,
}

impl OpenCodeTokens {
    /// What went in: the fresh input and both sides of the cache.
    pub(super) fn input_total(&self) -> i64 {
        self.input.saturating_add(self.cache.read).saturating_add(self.cache.write)
    }
    /// What came out, reasoning included.
    pub(super) fn output_total(&self) -> i64 {
        self.output.saturating_add(self.reasoning)
    }
}

fn count<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(count_opt(d)?.unwrap_or(0))
}
fn count_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(value.as_i64().or_else(|| value.as_f64().map(|n| n.round() as i64)))
}

/// `session.time`, in ms since the epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeSessionTime {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub created: Option<f64>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub updated: Option<f64>,
}

/// An upstream session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeSessionInfo {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(rename = "parentID", default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub time: Option<OpenCodeSessionTime>,
    /// Every other key of the object.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

rt::string_enum! {
    /// Who wrote a message.
    pub enum OpenCodeMessageRole { User = "user", Assistant = "assistant" }
}

/// `message.time`, in ms since the epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeMessageTime {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub created: Option<f64>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub completed: Option<f64>,
}

/// A message without its parts. Reading one fails only on a `role` that is neither of [`OpenCodeMessageRole`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeMessageInfo {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    pub role: OpenCodeMessageRole,
    #[serde(rename = "sessionID", default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(rename = "parentID", default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// `true` on a compaction's assistant message (`mode` and `agent` `"compaction"`: fixture 09): a summary, the answer to no
    /// prompt of the conversation. A user message carries its diffs here instead (fixture 09).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<Value>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub tokens: Option<OpenCodeTokens>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub finish: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub time: Option<OpenCodeMessageTime>,
    /// Every other key of the object (`providerID`, `modelID`, `model`, `error`, …).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The `time` of a part or a tool state, in ms since the epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeSpan {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub start: Option<f64>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub end: Option<f64>,
}

rt::string_enum! {
    /// Where a tool call stands.
    pub enum OpenCodeToolStatus { Pending = "pending", Running = "running", Completed = "completed", Error = "error", ..Other }
}
impl Default for OpenCodeToolStatus {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// A tool part's `state`: the fields the adapter reads, and `raw`, the object as it came, which is what it serialises as (a row's
/// `data.state`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenCodeToolState {
    pub status: OpenCodeToolStatus,
    pub input: Option<Map<String, Value>>,
    pub output: Option<String>,
    pub error: Option<String>,
    pub title: Option<String>,
    pub metadata: Option<Map<String, Value>>,
    pub time: Option<OpenCodeSpan>,
    pub raw: Map<String, Value>,
}

/// A field of an object, `None` when absent or of another shape.
fn field<T: serde::de::DeserializeOwned>(object: &Map<String, Value>, key: &str) -> Option<T> {
    serde_json::from_value(object.get(key)?.clone()).ok()
}

impl From<Map<String, Value>> for OpenCodeToolState {
    fn from(raw: Map<String, Value>) -> Self {
        Self {
            status: field(&raw, "status").unwrap_or_default(),
            input: field(&raw, "input"),
            output: field(&raw, "output"),
            error: field(&raw, "error"),
            title: field(&raw, "title"),
            metadata: field(&raw, "metadata"),
            time: field(&raw, "time"),
            raw,
        }
    }
}
impl Serialize for OpenCodeToolState {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.raw.serialize(s)
    }
}
impl<'de> Deserialize<'de> for OpenCodeToolState {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(lenient::<_, Map<String, Value>>(d)?.into())
    }
}

rt::string_enum! {
    /// Which stream an [`OpenCodeTextPart`] is.
    pub enum OpenCodeTextPartType { Text = "text", Reasoning = "reasoning" }
}

/// A `text` or `reasoning` part.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct OpenCodeTextPart {
    pub r#type: OpenCodeTextPartType,
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(rename = "messageID", default, deserialize_with = "lenient")]
    pub message_id: String,
    #[serde(rename = "sessionID", default, deserialize_with = "lenient")]
    pub session_id: Option<String>,
    /// `None` when the part came without one.
    #[serde(default, deserialize_with = "lenient")]
    pub text: Option<String>,
    /// Set on a part the server wrote itself, not the client: in 1.18.32 the answer a background `task` call prompts its parent
    /// with (fixtures README observation 27).
    #[serde(default, deserialize_with = "lenient")]
    pub synthetic: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub time: Option<OpenCodeSpan>,
}

/// A tool call.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct OpenCodeToolPart {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(rename = "messageID", default, deserialize_with = "lenient")]
    pub message_id: String,
    #[serde(rename = "sessionID", default, deserialize_with = "lenient")]
    pub session_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub tool: String,
    #[serde(rename = "callID", default, deserialize_with = "lenient")]
    pub call_id: String,
    #[serde(default)]
    pub state: OpenCodeToolState,
}

/// A model call's end, with what it used.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct OpenCodeStepFinishPart {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(rename = "messageID", default, deserialize_with = "lenient")]
    pub message_id: String,
    #[serde(rename = "sessionID", default, deserialize_with = "lenient")]
    pub session_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub reason: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub tokens: OpenCodeTokens,
    #[serde(default, deserialize_with = "lenient")]
    pub cost: Option<f64>,
}

/// A part of any other type: `step-start`, `file`, `agent`, `patch`, `snapshot`, `compaction`, …
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct OpenCodeOtherPart {
    #[serde(default, deserialize_with = "lenient")]
    pub r#type: String,
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(rename = "messageID", default, deserialize_with = "lenient")]
    pub message_id: String,
    #[serde(rename = "sessionID", default, deserialize_with = "lenient")]
    pub session_id: Option<String>,
    /// Every other key of the object.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One part of a message, told apart by its `type`.
#[derive(Clone, Debug, PartialEq)]
pub enum OpenCodePart {
    Text(OpenCodeTextPart),
    Tool(OpenCodeToolPart),
    StepFinish(OpenCodeStepFinishPart),
    Other(OpenCodeOtherPart),
}

impl OpenCodePart {
    /// `part.type`.
    pub fn r#type(&self) -> &str {
        match self {
            Self::Text(part) => part.r#type.as_str(),
            Self::Tool(_) => "tool",
            Self::StepFinish(_) => "step-finish",
            Self::Other(part) => &part.r#type,
        }
    }
    /// `part.id`.
    pub fn id(&self) -> &str {
        match self {
            Self::Text(part) => &part.id,
            Self::Tool(part) => &part.id,
            Self::StepFinish(part) => &part.id,
            Self::Other(part) => &part.id,
        }
    }
    /// `part.messageID`.
    pub fn message_id(&self) -> &str {
        match self {
            Self::Text(part) => &part.message_id,
            Self::Tool(part) => &part.message_id,
            Self::StepFinish(part) => &part.message_id,
            Self::Other(part) => &part.message_id,
        }
    }
    /// `part.sessionID`.
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Text(part) => part.session_id.as_deref(),
            Self::Tool(part) => part.session_id.as_deref(),
            Self::StepFinish(part) => part.session_id.as_deref(),
            Self::Other(part) => part.session_id.as_deref(),
        }
    }
}

/// Fails only on a value that is no object.
impl<'de> Deserialize<'de> for OpenCodePart {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        match value.get("type").and_then(Value::as_str) {
            Some("text" | "reasoning") => serde_json::from_value(value).map(Self::Text),
            Some("tool") => serde_json::from_value(value).map(Self::Tool),
            Some("step-finish") => serde_json::from_value(value).map(Self::StepFinish),
            _ => serde_json::from_value(value).map(Self::Other),
        }
        .map_err(serde::de::Error::custom)
    }
}

/// The tool part a request asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeToolRef {
    #[serde(rename = "messageID", default, deserialize_with = "lenient")]
    pub message_id: String,
    #[serde(rename = "callID", default, deserialize_with = "lenient")]
    pub call_id: String,
}

/// `permission.asked`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenCodePermissionRequest {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(rename = "sessionID", default, deserialize_with = "lenient")]
    pub session_id: String,
    /// `bash`, `read`, `edit`, `webfetch`, `external_directory`, `doom_loop`, …
    #[serde(default, deserialize_with = "lenient")]
    pub permission: String,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub patterns: Vec<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    /// The pattern list an `always` reply would persist: directory-wide, across every session on this server (fixtures README
    /// observation 9/10). It is what the "Allow for workspace" warning names.
    #[serde(default, deserialize_with = "strings_opt", skip_serializing_if = "Option::is_none")]
    pub always: Option<Vec<String>>,
    /// Links the ask to the exact tool part, so the card needs no text match.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub tool: Option<OpenCodeToolRef>,
}

/// One answer an [`OpenCodeQuestion`] offers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeQuestionOption {
    #[serde(default, deserialize_with = "lenient")]
    pub label: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One question of an [`OpenCodeQuestionRequest`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeQuestion {
    #[serde(default, deserialize_with = "lenient")]
    pub question: String,
    #[serde(default, deserialize_with = "lenient")]
    pub header: String,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub options: Vec<OpenCodeQuestionOption>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub multiple: Option<bool>,
}

/// `question.asked`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeQuestionRequest {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    /// `""` when the frame had none.
    #[serde(rename = "sessionID", default, deserialize_with = "lenient")]
    pub session_id: String,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub questions: Vec<OpenCodeQuestion>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub tool: Option<OpenCodeToolRef>,
}

rt::string_enum! {
    /// Where a todo stands.
    pub enum OpenCodeTodoStatus { Pending = "pending", InProgress = "in_progress", Completed = "completed", Cancelled = "cancelled", ..Other }
}
impl Default for OpenCodeTodoStatus {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// One entry of `todo.updated`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeTodo {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub content: String,
    #[serde(default, deserialize_with = "lenient")]
    pub status: OpenCodeTodoStatus,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
}

/// `properties.status` of `session.status`. A row that carries the whole object takes it from the raw frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenCodeSessionStatus {
    Idle,
    Busy,
    Retry { attempt: Option<i64>, message: Option<String> },
    /// A status this build does not know, which moves nothing.
    Other(String),
}

rt::string_enum! {
    /// The answer to a permission.
    pub enum OpenCodePermissionReply { Once = "once", Always = "always", Reject = "reject", ..Other }
}

/// A frame the demux maps: its `type`, and its `properties` as far as the demux reads them. Made by [`as_handled_event`].
#[derive(Clone, Debug, PartialEq)]
pub enum OpenCodeHandledEvent {
    /// `session.created`.
    SessionCreated { session_id: Option<String>, info: OpenCodeSessionInfo },
    /// `session.updated`.
    SessionUpdated { session_id: Option<String>, info: OpenCodeSessionInfo },
    /// `session.deleted`.
    SessionDeleted { session_id: Option<String>, info: OpenCodeSessionInfo },
    /// `session.compacted`.
    SessionCompacted { session_id: String },
    /// `session.status`.
    SessionStatus { session_id: String, status: OpenCodeSessionStatus },
    /// `session.idle`.
    SessionIdle { session_id: String },
    /// `session.error`.
    SessionError { session_id: Option<String>, error: Option<Value> },
    /// `message.updated`.
    MessageUpdated { session_id: Option<String>, info: OpenCodeMessageInfo },
    /// `message.removed`.
    MessageRemoved { session_id: Option<String>, message_id: String },
    /// `message.part.updated`.
    MessagePartUpdated { session_id: Option<String>, part: OpenCodePart, time: Option<f64> },
    /// `message.part.delta`. `field` is `"text"` for BOTH `text` and `reasoning` parts (fixtures README observation 4): the stream
    /// kind comes from the PART's `type`, never from this field.
    MessagePartDelta { session_id: Option<String>, message_id: String, part_id: String, field: String, delta: String },
    /// `message.part.removed`.
    MessagePartRemoved { session_id: Option<String>, message_id: String, part_id: String },
    /// `permission.asked`.
    PermissionAsked(OpenCodePermissionRequest),
    /// `permission.replied`.
    PermissionReplied { session_id: String, request_id: String, reply: OpenCodePermissionReply },
    /// `question.asked`.
    QuestionAsked(OpenCodeQuestionRequest),
    /// `question.replied`.
    QuestionReplied { session_id: String, request_id: String, answers: Vec<Vec<String>> },
    /// `question.rejected`.
    QuestionRejected { session_id: String, request_id: String },
    /// `todo.updated`.
    TodoUpdated { session_id: String, todos: Vec<OpenCodeTodo> },
    /// `command.executed`.
    CommandExecuted { session_id: String, name: String, arguments: Option<String>, message_id: String },
}

/// Anything that arrived on `GET /event` before it was classified.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeRawEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub r#type: String,
    /// `None` when the frame had no such key.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "rt::serde_ext::present")]
    pub properties: Option<Value>,
}

/// Whether this is a JSON object.
pub fn is_record(value: &Value) -> bool {
    value.is_object()
}

/// A frame off the SSE stream, before any type check: `None` unless it is an object with a non-empty `type`.
pub fn as_raw_event(value: &Value) -> Option<OpenCodeRawEvent> {
    let kind = value.get("type")?.as_str().filter(|kind| !kind.is_empty())?;
    Some(OpenCodeRawEvent {
        id: value.get("id").and_then(Value::as_str).map(str::to_owned),
        r#type: kind.to_owned(),
        properties: value.get("properties").cloned(),
    })
}

/// Whether the demux maps frames of this type.
pub fn is_handled_event_type(r#type: &str) -> bool {
    HANDLED_EVENT_TYPES.contains(&r#type)
}

/// Structural narrowing for the frames the demux maps. Deliberately shallow: this proves the fields the demux needs exist, nothing
/// more. A frame whose type is handled but whose shape is wrong is `None`, and falls through to the §10 warning.
pub fn as_handled_event(raw: &OpenCodeRawEvent) -> Option<OpenCodeHandledEvent> {
    let p = raw.properties.as_ref()?.as_object()?;
    let text = |key: &str| p.get(key).and_then(Value::as_str).map(str::to_owned);
    // A key the frame's guard does not ask for reads as `""` when it is missing.
    let session = || text("sessionID").unwrap_or_default();
    let info = || p.get("info").filter(|info| info.get("id").is_some_and(Value::is_string));
    Some(match raw.r#type.as_str() {
        kind @ ("session.created" | "session.updated" | "session.deleted") => {
            info()?;
            let (session_id, info) = (text("sessionID"), field(p, "info")?);
            match kind {
                "session.created" => OpenCodeHandledEvent::SessionCreated { session_id, info },
                "session.updated" => OpenCodeHandledEvent::SessionUpdated { session_id, info },
                _ => OpenCodeHandledEvent::SessionDeleted { session_id, info },
            }
        }
        "session.compacted" => OpenCodeHandledEvent::SessionCompacted { session_id: text("sessionID")? },
        "session.idle" => OpenCodeHandledEvent::SessionIdle { session_id: text("sessionID")? },
        "session.status" => {
            let session_id = text("sessionID")?;
            let status = p.get("status")?.as_object()?;
            let status = match status.get("type")?.as_str()? {
                "idle" => OpenCodeSessionStatus::Idle,
                "busy" => OpenCodeSessionStatus::Busy,
                "retry" => OpenCodeSessionStatus::Retry {
                    attempt: status.get("attempt").and_then(rt::json::int),
                    message: status.get("message").and_then(Value::as_str).map(str::to_owned),
                },
                other => OpenCodeSessionStatus::Other(other.to_owned()),
            };
            OpenCodeHandledEvent::SessionStatus { session_id, status }
        }
        "session.error" => OpenCodeHandledEvent::SessionError { session_id: text("sessionID"), error: p.get("error").cloned() },
        "message.updated" => {
            OpenCodeMessageRole::from_name(info()?.get("role")?.as_str()?)?;
            OpenCodeHandledEvent::MessageUpdated { session_id: text("sessionID"), info: field(p, "info")? }
        }
        "message.removed" => OpenCodeHandledEvent::MessageRemoved { session_id: text("sessionID"), message_id: text("messageID")? },
        "message.part.updated" => {
            let part = p.get("part")?.as_object()?;
            if !["id", "messageID", "type"].iter().all(|key| part.get(*key).is_some_and(Value::is_string)) {
                return None;
            }
            OpenCodeHandledEvent::MessagePartUpdated {
                session_id: text("sessionID"),
                part: field(p, "part")?,
                time: p.get("time").and_then(Value::as_f64),
            }
        }
        "message.part.delta" => OpenCodeHandledEvent::MessagePartDelta {
            session_id: text("sessionID"),
            message_id: text("messageID")?,
            part_id: text("partID")?,
            field: text("field")?,
            delta: text("delta")?,
        },
        "message.part.removed" => {
            OpenCodeHandledEvent::MessagePartRemoved { session_id: text("sessionID"), message_id: text("messageID")?, part_id: text("partID")? }
        }
        "permission.asked" => {
            text("id")?;
            text("sessionID")?;
            text("permission")?;
            OpenCodeHandledEvent::PermissionAsked(serde_json::from_value(p.clone().into()).ok()?)
        }
        "permission.replied" => OpenCodeHandledEvent::PermissionReplied {
            session_id: session(),
            request_id: text("requestID")?,
            reply: OpenCodePermissionReply::from_name(&text("reply")?),
        },
        "question.asked" => {
            text("id")?;
            p.get("questions")?.as_array()?;
            OpenCodeHandledEvent::QuestionAsked(serde_json::from_value(p.clone().into()).ok()?)
        }
        "question.replied" => OpenCodeHandledEvent::QuestionReplied {
            session_id: session(),
            request_id: text("requestID")?,
            answers: p.get("answers").and_then(Value::as_array).map(|answers| answers.iter().map(strings).collect()).unwrap_or_default(),
        },
        "question.rejected" => OpenCodeHandledEvent::QuestionRejected { session_id: session(), request_id: text("requestID")? },
        "todo.updated" => {
            let session_id = text("sessionID")?;
            let todos = p.get("todos")?.as_array()?;
            OpenCodeHandledEvent::TodoUpdated {
                session_id,
                todos: todos.iter().filter_map(|todo| serde_json::from_value(todo.clone()).ok()).collect(),
            }
        }
        "command.executed" => OpenCodeHandledEvent::CommandExecuted {
            session_id: session(),
            name: text("name")?,
            arguments: text("arguments"),
            message_id: text("messageID")?,
        },
        _ => return None,
    })
}

/// [`strings`] of an array, `None` for anything else.
fn strings_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(value.is_array().then(|| strings(&value)))
}

/// The strings of an array.
fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

/// The owning session of a frame. `session.created` / `session.updated` carry it as `properties.info.id` rather than
/// `properties.sessionID`, so an extractor must read **both** (fixtures README observation 19).
pub fn event_session_id(raw: &OpenCodeRawEvent) -> Option<&str> {
    let properties = raw.properties.as_ref()?;
    fn text(value: Option<&Value>) -> Option<&str> {
        value?.as_str().filter(|id| !id.is_empty())
    }
    text(properties.get("sessionID")).or_else(|| text(properties.get("info")?.get("id")))
}

/// Request events are the only child-session frames T3 lets through (§4.5).
pub fn is_request_event_type(r#type: &str) -> bool {
    matches!(r#type, "permission.asked" | "permission.replied" | "question.asked" | "question.replied" | "question.rejected")
}

#[cfg(test)]
#[path = "protocol_test.rs"]
mod protocol_test;
