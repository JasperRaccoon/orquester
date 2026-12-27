//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ResourceContent.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;

/// The `ResourceContent` with a `text`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceContentText {
    /// The URI of this resource.
    pub uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    pub text: String,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub _meta: Option<JsonValue>,
    /// What this build does not know, as it came.
    #[serde(flatten)]
    pub extra: ::serde_json::Map<String, Value>,
}

/// The `ResourceContent` with a `blob`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceContentBlob {
    /// The URI of this resource.
    pub uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    pub blob: String,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub _meta: Option<JsonValue>,
    /// What this build does not know, as it came.
    #[serde(flatten)]
    pub extra: ::serde_json::Map<String, Value>,
}

/// Contents returned when reading a resource from an MCP server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResourceContent {
    Text(ResourceContentText),
    Blob(ResourceContentBlob),
    /// One of another shape, as it came.
    Unrecognized(Value),
}
impl Default for ResourceContent {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}
