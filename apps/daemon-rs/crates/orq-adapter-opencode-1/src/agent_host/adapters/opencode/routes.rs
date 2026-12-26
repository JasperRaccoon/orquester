//! Port of apps/daemon/src/agent-host/adapters/opencode/routes.ts
//!
//! Agent host: the exact OpenCode routes this adapter uses, in one place (spec §4.5 OpenCode), plus the request/response views they
//! exchange.
//!
//! 1.18.5 ships **three** spellings of "reply to a permission" (fixtures README observation 3):
//!
//! ```text
//! POST /permission/{requestID}/reply                             ← the one that works
//! POST /session/{sessionID}/permissions/{permissionID}           ← the SDK trap §4.5 names
//! POST /api/session/{sessionID}/permission/{requestID}/reply     ← new in 1.18.5
//! ```
//!
//! Keeping every path here is what stops one of the other two creeping into a call site later.
//!
//! The response views are decode-tolerant, as in `protocol.rs`: a field of the wrong shape reads as absent.
use super::ruleset::OpenCodePermissionRuleset;
use indexmap::IndexMap;
use orq_adapter_codex_3::agent_host::adapters::opencode::protocol::OpenCodeMessageRole;
use rt::serde_ext::{lenient, lenient_vec};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

pub use orq_adapter_codex_3::agent_host::adapters::opencode::protocol::OpenCodeSessionInfo;

/// `openCodeRoutes`: every path, relative to the server's base URL.
pub mod open_code_routes {
    use rt::uri::encode_uri_component;

    pub const HEALTH: &str = "/global/health";
    pub const PROVIDERS: &str = "/provider";
    pub const AGENTS: &str = "/agent";
    pub const COMMANDS: &str = "/command";
    pub const SKILLS: &str = "/skill";
    pub const SESSIONS: &str = "/session";
    pub const SESSION_STATUS: &str = "/session/status";
    pub const PERMISSIONS: &str = "/permission";
    pub const QUESTIONS: &str = "/question";
    /// `POST {name, config}`: add an MCP server to the directory's instance, in memory (`session_tools.rs`).
    pub const MCP: &str = "/mcp";

    /// One session.
    pub fn session(id: &str) -> String {
        format!("/session/{id}")
    }
    /// A session's child sessions.
    pub fn children(id: &str) -> String {
        format!("/session/{id}/children")
    }
    /// A session's messages.
    pub fn messages(id: &str) -> String {
        format!("/session/{id}/message")
    }
    /// One message of a session.
    pub fn message(session_id: &str, message_id: &str) -> String {
        format!("/session/{session_id}/message/{message_id}")
    }
    /// Submit a prompt; answers 204 at once.
    pub fn prompt_async(id: &str) -> String {
        format!("/session/{id}/prompt_async")
    }
    /// Run a slash command.
    pub fn command(id: &str) -> String {
        format!("/session/{id}/command")
    }
    /// End a session's run.
    pub fn abort(id: &str) -> String {
        format!("/session/{id}/abort")
    }
    /// Compact a session.
    pub fn summarize(id: &str) -> String {
        format!("/session/{id}/summarize")
    }
    /// Copy a session.
    pub fn fork(id: &str) -> String {
        format!("/session/{id}/fork")
    }
    /// Answer a permission.
    pub fn permission_reply(request_id: &str) -> String {
        format!("/permission/{request_id}/reply")
    }
    /// Answer a question.
    pub fn question_reply(request_id: &str) -> String {
        format!("/question/{request_id}/reply")
    }
    /// The route T3 never calls; §6.2's `/dismiss` uses it.
    pub fn question_reject(request_id: &str) -> String {
        format!("/question/{request_id}/reject")
    }
    /// Disconnect an MCP server on the directory's instance.
    pub fn mcp_disconnect(name: &str) -> String {
        format!("/mcp/{}/disconnect", encode_uri_component(name))
    }
}

// --- Request bodies ---

/// A part of a prompt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum OpenCodePartInput {
    Text { text: String },
    /// `url` is a `file://` URL: the server reads it off this host's disk.
    File { mime: String, filename: String, url: String },
}

/// `POST /session`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSessionBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Sent at **create** as well as by `PATCH`: `session.created` echoes it back in full, and sending it here closes the window in
    /// which a session exists with default permissions (fixtures README observation 24).
    pub permission: OpenCodePermissionRuleset,
}

/// `PATCH /session/{id}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSessionBody {
    pub permission: OpenCodePermissionRuleset,
}

/// A model as `prompt_async` names it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptAsyncModel {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[serde(rename = "modelID")]
    pub model_id: String,
}

/// `prompt_async` takes `{providerID, modelID}`; `command` takes a **string**.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptAsyncBody {
    #[serde(rename = "messageID")]
    pub message_id: String,
    pub model: PromptAsyncModel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    pub parts: Vec<OpenCodePartInput>,
}

/// `POST /session/{id}/command`. It accepts **no** `system` addendum; the schema has none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCommandBody {
    #[serde(rename = "messageID")]
    pub message_id: String,
    pub command: String,
    pub arguments: String,
    /// `"<providerID>/<modelID>"`: the asymmetry with `prompt_async` is real.
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    pub parts: Vec<OpenCodePartInput>,
}

/// `POST /session/{id}/summarize`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummarizeBody {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[serde(rename = "modelID")]
    pub model_id: String,
    /// Always `false`.
    pub auto: bool,
}

/// `POST /session/{id}/fork`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkBody {
    /// Absent = fork the whole history (and re-mint every message id).
    #[serde(rename = "messageID", default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
}

// --- Response views ---

/// One entry of `GET /session/{id}/message`. `info` and the parts stay as they came: they are a thread snapshot's opaque items, which
/// `history.rs` reads. Reading one never fails: `info` is `null`, and `parts` empty, where the entry has none.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct OpenCodeMessageWithParts {
    pub info: Value,
    pub parts: Vec<Value>,
}

impl OpenCodeMessageWithParts {
    /// `info.id`.
    pub fn id(&self) -> Option<&str> {
        self.info.get("id")?.as_str()
    }
    /// `info.role`.
    pub fn role(&self) -> Option<OpenCodeMessageRole> {
        OpenCodeMessageRole::from_name(self.info.get("role")?.as_str()?)
    }
    /// `info.parentID`.
    pub fn parent_id(&self) -> Option<&str> {
        self.info.get("parentID")?.as_str()
    }
}
impl From<Value> for OpenCodeMessageWithParts {
    fn from(mut entry: Value) -> Self {
        let mut take = |key: &str| entry.get_mut(key).map(Value::take).unwrap_or_default();
        let (info, parts) = (take("info"), take("parts"));
        Self { info, parts: if let Value::Array(parts) = parts { parts } else { vec![] } }
    }
}
impl<'de> Deserialize<'de> for OpenCodeMessageWithParts {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Value::deserialize(d)?.into())
    }
}

/// One session's entry in [`SessionStatusMap`]. Reading one never fails: its type is `""` where it has none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Value")]
pub struct OpenCodeStatusRow {
    /// `idle`, `busy`, `retry`, …
    pub r#type: String,
}
impl From<Value> for OpenCodeStatusRow {
    fn from(entry: Value) -> Self {
        Self { r#type: rt::json::get_str(&entry, &["type"]).unwrap_or_default().to_owned() }
    }
}

/// `GET /session/status`, by session id. A session that is not in it is idle.
pub type SessionStatusMap = IndexMap<String, Option<OpenCodeStatusRow>>;

/// One entry of `GET /command`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeCommandRow {
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `"skill"` rows reappear as skills and are dropped from the command list.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Present on every row in 1.18.5, but one optional field from throwing.
    #[serde(default, deserialize_with = "lenient_strings", skip_serializing_if = "Option::is_none")]
    pub hints: Option<Vec<String>>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub subtask: Option<bool>,
}

rt::string_enum! {
    /// Where an agent can run.
    pub enum OpenCodeAgentMode { Primary = "primary", Subagent = "subagent", All = "all", ..Other }
}

/// One entry of `GET /agent`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeAgentRow {
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub mode: Option<OpenCodeAgentMode>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One entry of `GET /skill`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeSkillRow {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

/// `variant.reasoning`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeVariantReasoning {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// One value of [`OpenCodeModelRow::variants`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeModelVariant {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<OpenCodeVariantReasoning>,
}

/// `model.limit`, in tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeModelLimit {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub context: Option<f64>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
}

/// One model of an [`OpenCodeProviderRow`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeModelRow {
    /// `None` falls back to the model's key.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// An **object**, not an array, and its values name the reasoning effort. A value of another shape is `None`: its key still counts.
    #[serde(default, deserialize_with = "lenient_map", skip_serializing_if = "Option::is_none")]
    pub variants: Option<IndexMap<String, Option<OpenCodeModelVariant>>>,
    /// `context` is the model's window: §7.6's denominator. Present on every row in 1.18.5, optional here because a provider the
    /// catalogue only partly describes must degrade the meter, not break the snapshot.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub limit: Option<OpenCodeModelLimit>,
}

/// One provider of [`ProviderListResponse::all`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeProviderRow {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// By the model's key. `None` when the row has no such object.
    #[serde(default, deserialize_with = "lenient_map", skip_serializing_if = "Option::is_none")]
    pub models: Option<IndexMap<String, Option<OpenCodeModelRow>>>,
}

/// `GET /provider`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderListResponse {
    #[serde(default, deserialize_with = "lenient_vec")]
    pub all: Vec<OpenCodeProviderRow>,
    /// Login is inferred from this being non-empty: there is no `auth list`.
    #[serde(default, deserialize_with = "lenient_vec")]
    pub connected: Vec<String>,
    /// By the provider's id. An entry that names no model costs itself, not the others.
    #[serde(default, deserialize_with = "string_values", skip_serializing_if = "Option::is_none")]
    pub default: Option<IndexMap<String, String>>,
}

/// An object whose values are each tolerated on their own; anything else is `None`.
fn lenient_map<'de, D: Deserializer<'de>, T: serde::de::DeserializeOwned>(d: D) -> Result<Option<IndexMap<String, Option<T>>>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Object(map) => Some(map.into_iter().map(|(key, value)| (key, serde_json::from_value(value).ok())).collect()),
        _ => None,
    })
}

/// The strings of an object's values; anything that is no object is `None`.
fn string_values<'de, D: Deserializer<'de>>(d: D) -> Result<Option<IndexMap<String, String>>, D::Error> {
    let values = lenient_map(d)?;
    Ok(values.map(|values| values.into_iter().filter_map(|(key, value)| Some((key, value?))).collect()))
}

/// The strings of an array; anything that is no array is `None`.
fn lenient_strings<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(value.as_array().map(|list| list.iter().filter_map(Value::as_str).map(str::to_owned).collect()))
}

#[cfg(test)]
#[path = "routes_test.rs"]
mod routes_test;
