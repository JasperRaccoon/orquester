//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConnectorMetadata.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::AppToolSummary;

/// EXPERIMENTAL - metadata returned by app/read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConnectorMetadata {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub icon_url: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub icon_url_dark: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub distribution_channel: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub install_url: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub plugin_display_names: Vec<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub tool_summaries: Option<Vec<AppToolSummary>>,
}
