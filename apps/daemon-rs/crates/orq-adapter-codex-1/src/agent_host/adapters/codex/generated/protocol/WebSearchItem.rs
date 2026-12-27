//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/WebSearchItem.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::serde_json::JsonValue;
use crate::agent_host::adapters::codex::generated::protocol::v2::WebSearchAction;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebSearchItem {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub query: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub action: Option<WebSearchAction>,
    /// Structured search results returned out-of-band by standalone web search.
    ///
    /// These stay as opaque JSON at the extension/app-server boundary so new
    /// result fields and result types can pass through without a Codex release.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub results: Option<Vec<JsonValue>>,
}
