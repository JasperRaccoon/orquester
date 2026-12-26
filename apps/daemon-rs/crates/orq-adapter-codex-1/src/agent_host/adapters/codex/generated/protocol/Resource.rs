//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/Resource.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;

/// A known resource that the server is capable of reading.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Resource {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<JsonValue>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub size: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub uri: String,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub icons: Option<Vec<JsonValue>>,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub _meta: Option<JsonValue>,
}
