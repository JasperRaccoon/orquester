//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentConfigMigrationItem.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ExternalAgentConfigMigrationItemType, MigrationDetails};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalAgentConfigMigrationItem {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub item_type: ExternalAgentConfigMigrationItemType,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: String,
    /// Null or empty means home-scoped migration; non-empty means repo-scoped migration.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub details: Option<MigrationDetails>,
}
