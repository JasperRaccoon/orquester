//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppsReadResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ConnectorMetadata;

/// EXPERIMENTAL - app/read response.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppsReadResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub apps: Vec<ConnectorMetadata>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub missing_app_ids: Vec<String>,
}
