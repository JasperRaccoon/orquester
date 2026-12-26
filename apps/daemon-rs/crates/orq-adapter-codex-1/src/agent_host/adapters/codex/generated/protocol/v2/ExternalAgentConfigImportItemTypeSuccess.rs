//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentConfigImportItemTypeSuccess.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ExternalAgentConfigMigrationItemType;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalAgentConfigImportItemTypeSuccess {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub item_type: ExternalAgentConfigMigrationItemType,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub source: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub target: Option<String>,
    /// Original title for an imported session; null for other item types.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub title: Option<String>,
}
